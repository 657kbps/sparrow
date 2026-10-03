import assert from 'node:assert/strict';
import { rename, symlink, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { it } from 'node:test';
import { setTimeout } from 'node:timers/promises';
import { temporaryDirectory } from '../testing/support';
import { PermissionManager } from './manager';

it('rechecks symlink targets after a waiting approval and before reusing a session grant', {
  timeout: 5000,
}, async (t) => {
  const cwd = await temporaryDirectory(t);
  await writeFile(path.join(cwd, 'safe'), 'safe');
  await writeFile(path.join(cwd, '.env'), 'secret');
  const alias = path.join(cwd, 'alias');
  await symlink('safe', alias);
  const manager = new PermissionManager({ '*': 'ask', path: { '*.env': 'deny' } }, () => {});
  const context = { cwd, signal: new AbortController().signal };
  const waiting = manager.authorize('read', { path: 'alias' }, context);
  for (let attempt = 0; manager.request() === null && attempt < 100; attempt++) await setTimeout(1);
  const first = manager.request();
  assert.ok(first);
  await rename(alias, path.join(cwd, 'original-alias'));
  await symlink('.env', alias);
  manager.respond(first.id, 'allow_session');
  await assert.rejects(waiting, /Permission denied/);
  await rename(alias, path.join(cwd, 'secret-alias'));
  await symlink('safe', alias);
  const allowed = manager.authorize('read', { path: 'alias' }, context);
  for (let attempt = 0; manager.request() === null && attempt < 100; attempt++) await setTimeout(1);
  const second = manager.request();
  assert.ok(second);
  assert.equal(second.surface, 'path');
  manager.respond(second.id, 'allow_session');
  for (
    let attempt = 0;
    manager.request()?.id === second.id || manager.request() === null;
    attempt++
  ) {
    assert.ok(attempt < 500, 'Expected the read permission request');
    await setTimeout(1);
  }
  const tool = manager.request();
  assert.ok(tool);
  assert.equal(tool.surface, 'read');
  manager.respond(tool.id, 'allow_session');
  await allowed;
  await manager.authorize('read', { path: 'alias' }, context);
  await rename(alias, path.join(cwd, 'granted-alias'));
  await symlink('.env', alias);
  await assert.rejects(manager.authorize('read', { path: 'alias' }, context), /Permission denied/);
  assert.equal(manager.request(), null);
  await symlink('.new.env', path.join(cwd, 'dangling'));
  await assert.rejects(
    manager.authorize('write', { path: 'dangling', content: 'secret' }, context),
    /Permission denied/,
  );
});
