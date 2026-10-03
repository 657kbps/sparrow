import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readdir, readFile, rename, stat, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { describe, it } from 'node:test';
import { imageBytes } from '../testing/images';
import { assistant, temporaryDirectory } from '../testing/support';
import type { Session } from './schema';
import { SessionStore } from './store';

function session(cwd: string): Session {
  return {
    version: 1,
    id: randomUUID(),
    cwd,
    provider: 'deepseek',
    model: 'deepseek-flash',
    thinkingLevel: 'off',
    messages: [{ role: 'user', content: 'hello', timestamp: 1 }],
  };
}
describe('session persistence', () => {
  it('lists only current-directory snapshots with first-user-message names without changing the latest pointer', async (t) => {
    const root = await temporaryDirectory(t);
    const store = new SessionStore(root, process.cwd());
    assert.deepEqual(await store.list(), []);
    const first = session(process.cwd());
    first.messages = [{ role: 'user', content: 'First user\nmessage', timestamp: 1 }];
    await store.save(first);
    const empty = session(process.cwd());
    empty.messages = [];
    await store.save(empty);
    const [directory] = await readdir(root);
    assert.ok(directory);
    const corruptId = randomUUID();
    await writeFile(path.join(root, directory, `${corruptId}.json`), '{broken');
    const other = new SessionStore(root, '/another/project');
    await other.save(session('/another/project'));
    const summaries = await store.list();
    assert.equal(summaries.length, 2);
    assert.equal(summaries.find((item) => item.id === first.id)?.title, 'First user\nmessage');
    assert.equal(summaries.find((item) => item.id === empty.id)?.title, 'New session');
    assert.ok(summaries[0] && summaries[1] && summaries[0].updatedAt >= summaries[1].updatedAt);
    assert.deepEqual(await store.load(first.id), first);
    assert.deepEqual(await store.load(), empty);
    await assert.rejects(store.load('../escape'));
    await assert.rejects(store.load(randomUUID()));
    assert.equal(
      await readFile(path.join(root, directory, `${corruptId}.json`), 'utf8'),
      '{broken',
    );
  });
  it('atomically saves, resumes and retains older sessions with private permissions', async (t) => {
    const root = await temporaryDirectory(t);
    const store = new SessionStore(root, process.cwd());
    assert.equal(await store.load(), null);
    const first = session(process.cwd());
    await store.save(first);
    assert.deepEqual(await store.load(), first);
    const second = session(process.cwd());
    await store.save(second);
    assert.deepEqual(await store.load(), second);
    const [project] = await readdir(root);
    assert.ok(project);
    const directory = path.join(root, project);
    assert.equal((await readdir(directory)).filter((name) => name.endsWith('.tmp')).length, 0);
    assert.deepEqual(
      JSON.parse(await readFile(path.join(directory, `${first.id}.json`), 'utf8')),
      first,
    );
    assert.equal((await stat(path.join(directory, `${first.id}.json`))).mode & 0o777, 0o600);
    assert.equal(await new SessionStore(root, '/another/project').load(), null);
  });
  it('rejects corrupt data without overwriting it', async (t) => {
    const root = await temporaryDirectory(t);
    const store = new SessionStore(root, process.cwd());
    const current = session(process.cwd());
    await store.save(current);
    const [project] = await readdir(root);
    assert.ok(project);
    const file = path.join(root, project, `${current.id}.json`);
    await writeFile(file, '{broken');
    await assert.rejects(store.load());
    assert.equal(await readFile(file, 'utf8'), '{broken');
  });
  it('preserves provider metadata and reasoning signatures through validation and persistence', async (t) => {
    const root = await temporaryDirectory(t);
    const store = new SessionStore(root, process.cwd());
    const current = session(process.cwd());
    const message = Object.assign(
      assistant([
        { type: 'thinking', thinking: 'analysis', thinkingSignature: 'signed-reasoning' },
      ]),
      { providerMetadata: { cacheKey: 'keep-me' } },
    );
    Object.assign(message.usage, { providerUsage: 42 });
    current.messages.push(message);
    await store.save(current);
    assert.deepEqual(await store.load(), current);
  });
  it('persists and restores tool image attachments without losing provider metadata', async (t) => {
    const root = await temporaryDirectory(t);
    const store = new SessionStore(root, process.cwd());
    const current = session(process.cwd());
    current.messages.push(
      assistant(
        [{ type: 'toolCall', id: 'read-image', name: 'read', arguments: { path: 'image.png' } }],
        'toolUse',
      ),
      {
        role: 'toolResult',
        toolCallId: 'read-image',
        toolName: 'read',
        isError: false,
        timestamp: 2,
        content: [
          { type: 'text', text: 'Read image file [image/png]' },
          Object.assign(
            {
              type: 'image' as const,
              data: imageBytes().toString('base64'),
              mimeType: 'image/png',
            },
            { providerMetadata: { preserve: true } },
          ),
        ],
      },
    );
    await store.save(current);
    assert.deepEqual(await new SessionStore(root, process.cwd()).load(), current);
    const [project] = await readdir(root);
    assert.ok(project);
    const file = path.join(root, project, `${current.id}.json`);
    const saved = JSON.parse(await readFile(file, 'utf8'));
    for (const invalid of [
      { type: 'image', data: '', mimeType: 'image/png' },
      { type: 'image', data: 12, mimeType: 'image/png' },
      { type: 'image', data: 'YWJj', mimeType: 'image/svg+xml' },
    ]) {
      const changed = structuredClone(saved);
      changed.messages.at(-1).content[1] = invalid;
      await writeFile(file, JSON.stringify(changed));
      await assert.rejects(store.load(), /Cannot read saved session/);
    }
  });
  it('rejects mismatched session identity and directory without overwriting data', async (t) => {
    const root = await temporaryDirectory(t);
    const store = new SessionStore(root, process.cwd());
    const current = session(process.cwd());
    await store.save(current);
    const [project] = await readdir(root);
    assert.ok(project);
    const directory = path.join(root, project);
    const file = path.join(directory, `${current.id}.json`);
    for (const changed of [
      { ...current, id: randomUUID() },
      { ...current, cwd: '/different/project' },
    ]) {
      const raw = JSON.stringify(changed);
      await writeFile(file, raw);
      await assert.rejects(store.load(), /Cannot read saved session/);
      assert.equal(await readFile(file, 'utf8'), raw);
    }
    await assert.rejects(store.save({ ...current, cwd: '/different/project' }), /directory/);
    assert.equal(
      JSON.parse(await readFile(path.join(directory, 'latest.json'), 'utf8')),
      current.id,
    );
  });
  it('captures a submitted snapshot before the caller can mutate the live session', async (t) => {
    const root = await temporaryDirectory(t);
    const store = new SessionStore(root, process.cwd());
    const current = session(process.cwd());
    const expected = structuredClone(current);
    const saving = store.save(current);
    current.messages.push({ role: 'user', content: 'not submitted yet', timestamp: 2 });
    current.model = 'next-model';
    await saving;
    assert.deepEqual(await store.load(), expected);
  });

  it('serializes concurrent saves and leaves the latest pointer at the last submitted snapshot', async (t) => {
    const root = await temporaryDirectory(t);
    const store = new SessionStore(root, process.cwd());
    const sessions = Array.from({ length: 16 }, () => session(process.cwd()));
    await Promise.all(sessions.map((snapshot) => store.save(snapshot)));
    assert.deepEqual(await store.load(), sessions.at(-1));
    assert.equal((await store.list()).length, sessions.length);
  });

  it('allows later saves after an earlier filesystem failure', async (t) => {
    const root = await temporaryDirectory(t);
    const directory = path.join(root, 'sessions');
    await writeFile(directory, 'blocking file');
    const store = new SessionStore(directory, process.cwd());
    const current = session(process.cwd());
    await assert.rejects(store.save(current));
    await rename(directory, path.join(root, 'original-file'));
    await store.save(current);
    assert.deepEqual(await store.load(), current);
  });

  it('rejects unsafe session IDs and invalid message shapes', async (t) => {
    const root = await temporaryDirectory(t);
    const store = new SessionStore(root, process.cwd());
    await assert.rejects(store.save({ ...session(process.cwd()), id: '../../escape' }));
    const invalid = { ...session(process.cwd()), messages: [{ role: 'assistant' }] };
    await assert.rejects(store.save(invalid as Session));
  });
});
