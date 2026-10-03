import { Message, Tool } from './Messages';

export function ToolScenes({ id }: { id: string }) {
  switch (id) {
    case 'tool-read':
      return (
        <>
          <Message kind="user">读取配置、图片和缺失文件。</Message>
          <Tool name="read" input={{ path: 'core/config/schema.ts', offset: 1, limit: 20 }}>
            {
              'export const configSchema = z.object({\n  compaction: compactionSchema,\n});\n\n[182 more lines in file. Use offset=21 to continue.]'
            }
          </Tool>
          <Tool name="read" input={{ path: 'docs/screenshot.png' }}>
            Read image file [image/png]
          </Tool>
          <Tool name="read" state="failure" input={{ path: 'config/missing.json' }}>
            ENOENT: no such file or directory, open 'config/missing.json'
          </Tool>
        </>
      );
    case 'tool-write':
      return (
        <>
          <Message kind="user">创建配置文件。</Message>
          <Tool name="write" input={{ path: 'config/settings.json', content: '{"retries":3}\n' }}>
            Successfully wrote to config/settings.json
          </Tool>
          <Tool
            name="write"
            state="pending"
            input={{ path: 'config/backup.json', content: '{}' }}
          />
          <Tool
            name="write"
            state="failure"
            input={{ path: '/protected/settings.json', content: '{}' }}
          >
            EACCES: permission denied, open '/protected/settings.json'
          </Tool>
        </>
      );
    case 'tool-edit':
      return (
        <>
          <Message kind="user">提高重试次数，保持其他配置不变。</Message>
          <Tool
            name="edit"
            input={{
              path: 'core/config/schema.ts',
              edits: [{ oldText: 'retries: 3', newText: 'retries: 5' }],
            }}
          >
            Successfully replaced 1 block(s) in core/config/schema.ts.
          </Tool>
          <Tool
            name="edit"
            state="failure"
            input={{
              path: 'core/config/schema.ts',
              edits: [{ oldText: 'retries: 3', newText: 'retries: 8' }],
            }}
          >
            Could not find the exact text in core/config/schema.ts.
          </Tool>
        </>
      );
    case 'tool-mcp':
      return (
        <>
          <Message kind="user">搜索 MCP 工具，查看描述并读取文件。</Message>
          <Tool name="mcp" input={{ search: 'read file' }}>
            {'{"items":[{"name":"filesystem:read_file","description":"Read file contents"}]}'}
          </Tool>
          <Tool name="mcp" input={{ describe: 'filesystem:read_file' }}>
            filesystem:read_file — Read file contents
          </Tool>
          <Tool
            name="mcp"
            state="running"
            input={{
              tool: 'filesystem:read_file',
              args: { path: '/workspace/config.json' },
            }}
          />
          <Tool
            name="mcp"
            state="failure"
            input={{ tool: 'remote:read', args: { path: '/workspace/config.json' } }}
          >
            MCP connection closed
          </Tool>
        </>
      );
    case 'tool-states':
      return (
        <>
          <Message kind="user">检查工具的等待、运行、成功、失败和完整输出。</Message>
          <Tool state="pending" command="git status --short" />
          <Tool state="running" command="pnpm run test:core">
            Checking tests...
          </Tool>
          <Tool command="git log">
            {Array.from(
              { length: 30 },
              (_, index) =>
                `commit ${index === 0 ? '912fe883410d32f18b0ced719cfd7c8c6fa51c5e' : index.toString(16).padStart(40, '0')}\nAuthor: 657kbps <kuyermqi@outlook.com>\nDate:   Sat Oct 3 18:52:39 2026 +0800\n\n    ${index === 0 ? 'feat(markdown): separate table body rows' : `test: cover case ${index}`}\n`,
            ).join('\n')}
          </Tool>
          <Tool state="failure" command="cargo test">
            error: test failed
          </Tool>
        </>
      );
    default:
      return null;
  }
}
