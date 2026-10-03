import assert from 'node:assert/strict';
import path from 'node:path';
import { it } from 'node:test';
import { setTimeout } from 'node:timers/promises';
import { temporaryDirectory } from '../testing/support';
import { PermissionManager } from './manager';

async function request(manager: PermissionManager) {
  for (let attempt = 0; manager.request() === null && attempt < 500; attempt++) await setTimeout(1);
  const pending = manager.request();
  assert.ok(pending);
  return pending;
}

it('grants matched Bash patterns across commands without permitting denies or different rules', {
  timeout: 5000,
}, async (t) => {
  const cwd = await temporaryDirectory(t);
  const manager = new PermissionManager(
    {
      '*': 'allow',
      bash: {
        '*': 'ask',
        'git status': 'allow',
        'git commit *': 'ask',
        'git commit -m forbidden': 'deny',
      },
    },
    () => {},
  );
  const context = { cwd, signal: t.signal };
  const command = 'git status && git commit -m first';
  const first = manager.authorize('bash', { command }, context);
  const pending = await request(manager);
  assert.deepEqual(pending.rules, ['bash: git commit *']);
  assert.equal(pending.command, 'git commit -m first');
  assert.equal(pending.fullCommand, command);
  assert.equal(pending.sessionScope, 'rules');
  manager.respond(pending.id, 'allow_session');
  await first;
  await manager.authorize('bash', { command: 'git commit -m second' }, context);
  assert.equal(manager.request(), null);
  await assert.rejects(
    manager.authorize('bash', { command: 'git commit -m forbidden' }, context),
    /Permission denied \(bash: git commit -m forbidden\)/,
  );
  assert.equal(manager.request(), null);
  const other = manager.authorize('bash', { command: 'git push' }, context);
  const next = await request(manager);
  assert.deepEqual(next.rules, ['bash: *']);
  manager.respond(next.id, 'deny', 'Do not push yet');
  await assert.rejects(other, /Permission denied by user: Do not push yet/);
});

it('isolates rule grants by tool and working directory rather than arguments', {
  timeout: 5000,
}, async (t) => {
  const cwd = await temporaryDirectory(t);
  const outside = await temporaryDirectory(t);
  const manager = new PermissionManager({ '*': 'ask' }, () => {});
  const context = { cwd, signal: t.signal };
  const first = manager.authorize('custom', { value: 1 }, context);
  manager.respond((await request(manager)).id, 'allow_session');
  await first;
  await manager.authorize('custom', { value: 2 }, context);
  for (const [tool, directory] of [
    ['other', cwd],
    ['custom', outside],
  ]) {
    assert.ok(tool && directory);
    const operation = manager.authorize(tool, { value: 2 }, { ...context, cwd: directory });
    manager.respond((await request(manager)).id, 'deny');
    await assert.rejects(operation, /denied by user/);
  }
  await manager.authorize('custom', { value: 3 }, context);
});

it('keeps wildcard Bash, external read and external write grants independent', {
  timeout: 5000,
}, async (t) => {
  const cwd = await temporaryDirectory(t);
  const outside = await temporaryDirectory(t);
  const manager = new PermissionManager(
    {
      '*': 'ask',
      external_directory_read: { '*': 'ask' },
      external_directory_write: { '*': 'ask' },
    },
    () => {},
  );
  const context = { cwd, signal: t.signal };
  const first = manager.authorize('bash', { command: 'echo first' }, context);
  manager.respond((await request(manager)).id, 'allow_session');
  await first;
  const read = manager.authorize(
    'bash',
    { command: `cat '${path.join(outside, 'first')}'` },
    context,
  );
  const pending = await request(manager);
  assert.deepEqual(pending.rules, ['external_directory_read: *']);
  manager.respond(pending.id, 'allow_session');
  await read;
  await manager.authorize('bash', { command: `cat '${path.join(outside, 'second')}'` }, context);
  const write = manager.authorize(
    'bash',
    { command: `echo value > '${path.join(outside, 'third')}'` },
    context,
  );
  const next = await request(manager);
  assert.deepEqual(next.rules, ['external_directory_write: *']);
  manager.respond(next.id, 'deny');
  await assert.rejects(write, /denied by user/);
});

it('confines analysis uncertainties to identical requests without granting a broad policy pattern', {
  timeout: 5000,
}, async (t) => {
  const cwd = await temporaryDirectory(t);
  const manager = new PermissionManager({ '*': 'ask' }, () => {});
  const context = { cwd, signal: t.signal };
  const first = manager.authorize('bash', { command: 'echo $HOME' }, context);
  const pending = await request(manager);
  assert.equal(pending.sessionScope, 'request');
  manager.respond(pending.id, 'allow_session');
  await first;
  await manager.authorize('bash', { command: 'echo $HOME' }, context);
  for (const command of ['echo $USER', 'echo static']) {
    const operation = manager.authorize('bash', { command }, context);
    const next = await request(manager);
    assert.equal(next.sessionScope, command === 'echo static' ? 'rules' : 'request');
    manager.respond(next.id, 'deny');
    await assert.rejects(operation, /denied by user/);
  }
});

it('rejects reasons on approval without consuming the pending request', {
  timeout: 5000,
}, async (t) => {
  const manager = new PermissionManager({ '*': 'ask' }, () => {});
  const operation = manager.authorize('custom', {}, { cwd: process.cwd(), signal: t.signal });
  const pending = await request(manager);
  assert.throws(
    () => manager.respond(pending.id, 'allow_once', 'reason'),
    /only accepted for permission denial/,
  );
  assert.equal(manager.request()?.id, pending.id);
  manager.respond(pending.id, 'deny', 'Please use another tool');
  await assert.rejects(operation, /Permission denied by user: Please use another tool/);
  assert.equal(manager.request(), null);
});
