import type { CSSProperties } from 'react';
import { useEffect, useRef, useState } from 'react';
import { McpPanel } from './McpPanel';
import { ExpandedBody, Message, Tool } from './Messages';
import { initialMcp, mcpKey } from './mcp';
import type { Colors } from './model';
import { model } from './model';
import { PermissionPanel } from './PermissionPanel';
import { permissionExamples } from './permissions';
import type { Scene } from './scenes';
import { helpText, sessions } from './scenes';
import { ToolScenes } from './ToolScenes';
import type { Demo } from './useDemo';

function Thought({
  children,
  elapsed,
  live = false,
  expanded = false,
}: {
  children: string;
  elapsed: number;
  live?: boolean;
  expanded?: boolean;
}) {
  const [open, setOpen] = useState(expanded);
  return (
    <details
      className="message thinking"
      open={open}
      onToggle={(event) => setOpen(event.currentTarget.open)}
    >
      <summary>
        {live ? `${model.spinnerFrame(elapsed)} Thinking` : model.thoughtLabel(open, elapsed)}
      </summary>
      <ExpandedBody onCollapse={() => setOpen(false)}>
        <pre>{children}</pre>
      </ExpandedBody>
    </details>
  );
}

function Code() {
  return (
    <pre className="code">
      <span className="code-fence">{'```typescript'}</span>
      {'\n'}
      <span className="keyword">const</span>
      {' retries: '}
      <span className="type">number</span>
      {' = '}
      <span className="number">3</span>
      {';\n'}
      <span className="keyword">function</span> <span className="function">readConfig</span>
      {'(file: '}
      <span className="type">string</span>
      {') {\n  '}
      <span className="comment">{'// 不覆盖用户配置'}</span>
      {'\n  '}
      <span className="keyword">return</span> <span className="function">parse</span>
      {'(file, '}
      <span className="string">{'"utf8"'}</span>
      {');\n}\n'}
      <span className="code-fence">{'```'}</span>
    </pre>
  );
}

function Conversation({
  id,
  thinking,
  compaction,
  thoughtDuration,
  compactDuration,
}: {
  id: string;
  thinking: Demo;
  compaction: Demo;
  thoughtDuration: number;
  compactDuration: number;
}) {
  if (id.startsWith('tool-')) return <ToolScenes id={id} />;
  const permission = permissionExamples[id];
  if (permission)
    return (
      <>
        <Message kind="user">检查配置，保留我的手动修改。</Message>
        <Message kind="assistant">下一步操作需要确认权限。</Message>
        <Tool name={permission.tool} state="pending" input={permission.input} />
      </>
    );
  switch (id) {
    case 'selection':
      return (
        <>
          <Message kind="user">检查选中文本的反色显示。</Message>
          <Message kind="assistant">
            已确认 <span className="selected-text">配置读取正常，用户修改不会被覆盖</span>
            ，接下来补充测试。
          </Message>
          <Tool command="git status --short" expanded>
            <span className="selected-tool-text"> M core/config/schema.ts</span>
          </Tool>
        </>
      );
    case 'clipboard':
      return (
        <>
          <Message kind="user">读取粘贴的图片文件。</Message>
          <Tool name="read" input={{ path: '/tmp/sparrow-paste-image.png' }}>
            Read image file [image/png]
          </Tool>
          <Message kind="assistant">TUI 显示图片读取提示，图片附件由模型处理。</Message>
        </>
      );
    case 'empty':
      return null;
    case 'overview':
      return (
        <>
          <Message kind="user">检查配置读取逻辑，并补充测试。</Message>
          <Thought elapsed={thinking.elapsed} live={thinking.finished === null}>
            {'正在检查配置读取和迁移逻辑。\n需要确保缺失配置不会覆盖已有文件。'}
          </Thought>
          <Thought elapsed={thoughtDuration}>
            {
              '先检查 **schema** 和 `迁移逻辑`，再补充边界测试。\n需要确保缺失配置不会覆盖已有文件。'
            }
          </Thought>
          <Tool command="pnpm run test:core">90 tests passed</Tool>
          <Message kind="assistant">
            <strong>已补充校验。</strong>
            <br />
            配置读取逻辑如下：
            <Code />
          </Message>
          <Tool state="failure" command="cargo test">
            error: test failed
          </Tool>
          <Message kind="notice">请求失败，请检查连接后重试。</Message>
        </>
      );
    case 'streaming':
      return (
        <>
          <Message kind="user">解释一下配置文件的加载顺序。</Message>
          <Thought elapsed={0} live expanded>
            {'已找到项目配置和用户配置入口。\n接下来确认环境变量的覆盖优先级。'}
          </Thought>
          <Message kind="assistant">
            配置会按以下顺序合并：
            <br />
            <br />
            1. 内置默认值
            <br />
            2. 用户级配置
            <br />
            3. 项目级配置
            <br />
            <br />
            环境变量会覆盖
            <span className="stream-caret" aria-hidden="true">
              ▌
            </span>
          </Message>
        </>
      );
    case 'tools':
      return (
        <>
          <Message kind="user">读取配置文件，跑测试，再检查构建结果。</Message>
          <Tool name="read" command="core/config/schema.ts">
            <pre>
              {'export const configSchema = z.object({\n  compaction: compactionSchema,\n});'}
            </pre>
          </Tool>
          <Tool command="pnpm run test:core">
            {
              '✔ loads project config\n✔ preserves user settings\n✔ rejects invalid config\n90 tests passed'
            }
          </Tool>
          <Tool state="running" command="pnpm exec tsc --noEmit">
            Checking types...
          </Tool>
        </>
      );
    case 'compact':
    case 'compact-done':
      return (
        <>
          <Message kind="user">继续检查剩下的边界情况，保留前面已确认的结论。</Message>
          <Message kind="assistant">
            已确认配置优先级和迁移行为，接下来检查损坏文件的恢复流程。
          </Message>
          <Tool name="read" command="core/config/store.ts">
            Loaded 218 lines
          </Tool>
          <Message kind="compaction">
            {id === 'compact-done'
              ? model.compactedLabel(compactDuration)
              : compaction.finished === null
                ? `${model.spinnerFrame(compaction.elapsed)} Compacting`
                : model.compactedLabel(compaction.elapsed)}
          </Message>
          {id === 'compact-done' && (
            <Message kind="assistant">
              损坏文件会触发校验错误，不会覆盖原文件。继续补充恢复流程测试。
            </Message>
          )}
        </>
      );
    case 'errors':
      return (
        <>
          <Message kind="user">运行测试并修复失败项。</Message>
          <Tool state="failure" command="cargo test">
            <pre>
              {
                '---- config::tests::invalid_file stdout ----\nassertion `left == right` failed\n  left: "invalid config"\n right: "missing config"\n\nerror: test failed, to rerun pass `--bin sparrow`'
              }
            </pre>
          </Tool>
          <Message kind="notice">
            Request failed: 429 Too Many Requests. Please retry later.
          </Message>
          <Message kind="notice">Cannot send command: connection closed</Message>
        </>
      );
    case 'cancelled':
      return (
        <>
          <Message kind="user">检查整个项目并给出重构建议。</Message>
          <Thought elapsed={120000}>
            {'优先检查 RPC 层、会话存储和渲染缓存。\n暂时不改动现有实现。'}
          </Thought>
          <Message kind="assistant">已完成 RPC 层检查，发现两处可以简化的错误处理。</Message>
          <Message kind="notice">Request cancelled.</Message>
        </>
      );
    case 'markdown':
      return (
        <>
          <Message kind="user">给出检查结果，包含列表、引用、表格和代码。</Message>
          <Message kind="assistant">
            <div className="markdown-heading">检查结果</div>
            <p>
              <strong>配置读取正常</strong>，还需要补充 <em>异常路径</em> 测试。入口是{' '}
              <code className="inline-code">readConfig()</code>。
            </p>
            <div>
              <span className="markdown-list-marker">•</span> 用户配置不会被覆盖
              <br />
              <span className="markdown-list-marker">•</span> 缺失文件使用默认值
              <br />　<span className="markdown-list-marker">◦</span> 项目配置优先于用户配置
            </div>
            <p className="markdown-quote">│ 建议先备份配置，再执行迁移。</p>
            <pre>
              <span className="markdown-table-header">场景 结果 下一步</span>
              {'\n'}
              <span className="markdown-table-border">────────── ───────── ──────────────</span>
              {
                '\n缺失配置    通过       无需修改\n损坏文件    待覆盖     增加测试\n旧版迁移    通过       保留备份'
              }
            </pre>
            <Code />
            <p>
              参考：
              <span className="markdown-link">https://example.com/configuration/loading-order</span>
            </p>
            <div className="markdown-rule">────────────────────────</div>
            <p>
              这是一段用于检查窄屏自动换行的较长中文说明，中英文混排 configuration、路径
              core/config/schema.ts 和数字 123456 应保持可读，不撑开预览区域。
            </p>
          </Message>
        </>
      );
    case 'multiline':
      return (
        <>
          <Message kind="user">补充测试时请遵守现有约定。</Message>
          <Message kind="assistant">
            好的，使用 Node.js 内置测试框架，覆盖正常、错误与边界情况。
          </Message>
        </>
      );
    default:
      return null;
  }
}

export function Terminal({
  colors,
  theme,
  scene,
  width,
  rows,
  onReturn,
  thinking,
  compaction,
  thoughtDuration,
  compactDuration,
}: {
  colors: Colors;
  theme: string;
  scene: Scene;
  width: string;
  rows: number;
  onReturn: () => void;
  thinking: Demo;
  compaction: Demo;
  thoughtDuration: number;
  compactDuration: number;
}) {
  const [selectedSession, setSelectedSession] = useState(0);
  const sessionList = useRef<HTMLDivElement>(null);
  const [mcpState, setMcpState] = useState(() => initialMcp(scene.id));
  const mcpContentRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (scene.id === 'sessions') {
      sessionList.current?.children[selectedSession]?.scrollIntoView({ block: 'nearest' });
    }
  }, [selectedSession, scene.id]);
  const style = Object.fromEntries(
    model.definitions.flatMap(([id]) =>
      (['foreground', 'background'] as const).map((channel) => [
        `--${id}-${channel === 'foreground' ? 'fg' : 'bg'}`,
        model.effectiveColor(id, channel, colors, theme),
      ]),
    ),
  ) as CSSProperties;
  const fullStyle = {
    ...style,
    '--terminal-blue': model.baseColor('ansi.4', theme),
    '--preview-rows': rows,
    width: width === 'full' ? '100%' : `${width}ch`,
  } as CSSProperties;
  return (
    <div
      className="terminal"
      style={fullStyle}
      role="application"
      tabIndex={scene.permission ? undefined : 0}
      aria-label="TUI 场景预览"
      onKeyDown={(event) => {
        if (scene.permission) return;
        if (scene.screen === 'mcp') {
          if (event.key === 'Escape' || (event.ctrlKey && event.key === '`')) {
            event.preventDefault();
            onReturn();
          } else if (['PageUp', 'PageDown'].includes(event.key)) {
            event.preventDefault();
            const content = mcpContentRef.current;
            if (content)
              content.scrollTop += (event.key === 'PageUp' ? -1 : 1) * content.clientHeight;
          } else if (['ArrowUp', 'ArrowDown', 'Home', 'End', ' ', 'Enter'].includes(event.key)) {
            event.preventDefault();
            setMcpState(mcpKey(mcpState, event.key));
          }
          return;
        }
        if (!scene.screen) return;
        if (event.key === 'Escape' || (event.key === 'Enter' && scene.id === 'sessions')) {
          event.preventDefault();
          onReturn();
        } else if (scene.id === 'sessions') {
          const next: Record<string, number> = {
            ArrowUp: selectedSession - 1,
            ArrowDown: selectedSession + 1,
            Home: 0,
            End: sessions.length - 1,
          };
          if (Object.hasOwn(next, event.key)) {
            event.preventDefault();
            setSelectedSession(Math.max(0, Math.min(sessions.length - 1, next[event.key])));
          }
        }
      }}
    >
      {scene.notice && <div className="terminal-notice">{scene.notice}</div>}
      {scene.screen === 'mcp' ? (
        <McpPanel state={mcpState} setState={setMcpState} contentRef={mcpContentRef} />
      ) : scene.screen ? (
        <div className="overlay">
          <div className="overlay-content" key={scene.id}>
            {scene.screen === 'help' ? (
              <pre className="help-text">{helpText}</pre>
            ) : (
              <>
                <div className="overlay-title">Sessions</div>
                {scene.id === 'sessions' ? (
                  <div ref={sessionList} role="listbox" aria-label="保存的会话">
                    {sessions.map(([title, date], index) => (
                      <button
                        type="button"
                        key={title}
                        className="session-row"
                        role="option"
                        aria-selected={selectedSession === index}
                        onClick={() => setSelectedSession(index)}
                      >
                        <span>{title}</span>
                        <time>{date}</time>
                      </button>
                    ))}
                  </div>
                ) : (
                  <div className="terminal-muted">
                    {scene.id === 'sessions-loading'
                      ? 'Loading sessions...'
                      : 'No saved sessions in this directory'}
                  </div>
                )}
              </>
            )}
          </div>
          <div className="overlay-footer terminal-muted">
            {scene.screen === 'help'
              ? 'Esc / Ctrl+H: return'
              : 'Up/Down: select  Enter: resume  Esc: return'}
          </div>
        </div>
      ) : (
        <>
          <div className="messages" key={scene.id}>
            <Conversation
              id={scene.id}
              thinking={thinking}
              compaction={compaction}
              thoughtDuration={thoughtDuration}
              compactDuration={compactDuration}
            />
          </div>
          {scene.permission ? (
            <PermissionPanel example={permissionExamples[scene.id]} />
          ) : (
            <div className="input">
              <div className="draft">
                {scene.draft}
                <span className="cursor"> </span>
              </div>
              <div className="status">
                <span className="context">
                  {scene.id === 'compact' && compaction.finished !== null
                    ? '21.3%/272K'
                    : scene.context}
                </span>
                <span className="model">deepseek-flash · high</span>
              </div>
            </div>
          )}
          <div className="input-edge" aria-hidden="true" />
          <div className="path">{scene.path ?? '~/Projects/sparrow'}</div>
        </>
      )}
    </div>
  );
}
