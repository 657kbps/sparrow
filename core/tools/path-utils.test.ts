import assert from 'node:assert/strict';
import { homedir } from 'node:os';
import { join, resolve } from 'node:path';
import { it } from 'node:test';
import { pathToFileURL } from 'node:url';
import { resolveToCwd } from './path-utils';

it('resolves relative and absolute paths, home shorthand and pi path conventions', () => {
  const cwd = '/workspace/project';
  assert.equal(resolveToCwd('src/file.ts', cwd), resolve(cwd, 'src/file.ts'));
  assert.equal(resolveToCwd('../file', cwd), resolve(cwd, '../file'));
  assert.equal(resolveToCwd('/absolute/file', cwd), '/absolute/file');
  assert.equal(resolveToCwd('~', cwd), homedir());
  assert.equal(resolveToCwd('~/file', cwd), join(homedir(), 'file'));
  assert.equal(resolveToCwd('@src/file.ts', cwd), resolve(cwd, 'src/file.ts'));
  assert.equal(resolveToCwd('name\u202Fspace', cwd), resolve(cwd, 'name space'));
  assert.equal(
    resolveToCwd(pathToFileURL('/absolute/with space').href, cwd),
    '/absolute/with space',
  );
});
