# RPC v5

## 启动与认证

```bash
sparrow --rpc             # 只启动核心服务，不启动 TUI
sparrow --rpc --port 3000 # 被占用时回退到系统分配的空闲端口
```

只监听 `127.0.0.1`，默认端口 0。`POST /rpc` 使用 JSON-RPC 2.0，`Content-Type: application/json`、`Authorization: Bearer <token>`，请求体上限 2 MiB。

stdout 首行是唯一的握手消息，其他日志写文件：

```json
{"type":"ready","protocolVersion":5,"port":12345,"token":"<local secret>","logFile":"/home/user/.local/state/sparrow/logs/sparrow-<id>-<pid>.log"}
```

token 自动随机生成，也可通过 `SPARROW_RPC_TOKEN` 指定。不要公开握手、记录 token 或转发端口。独立模式等待 SIGINT/SIGTERM；`SPARROW_MANAGED=1` 还监视父进程的 stdin 管道，EOF 后取消操作、保存并退出。

正常 TUI 直接使用进程内 core，不启动这个服务器，也不启动子进程。RPC 的配置、cwd、模型和存储同样只由 core 管理，不允许客户端注入配置/目录。

## 方法

除 `session.list` 返回数组外，成功结果为 `AgentState`。参数严格校验，未知字段拒绝；无参数方法可以省略 params，显式 params 必须为空对象。

| 方法 | params | 行为 |
| --- | --- | --- |
| `agent.initialize` | `{protocolVersion:5,resume?:boolean}` | 初始化一次，读取配置，创建/恢复会话。resume 默认 false。 |
| `agent.state` | `{}` | 完整展示状态，不含 provider 密钥和内部消息。 |
| `agent.prompt` | `{text:string}` | 非空文本，最多 1000000 个 UTF-16 单元；保存用户消息后确认，后台生成。 |
| `agent.cancel` | `{}` | 取消模型/工具/压缩及权限等待，完成保存后返回。 |
| `agent.reload` | `{}` | 空闲时重新读取应用/模型/MCP/AGENTS.md，返回当前会话状态；不重启、切换会话或追加消息。 |
| `agent.compact` | `{}` | 空闲时手动压缩上下文，立即确认、后台生成摘要；无可压缩历史时拒绝。 |
| `permission.respond` | `{id:UUID,decision:'allow_once'|'allow_session'|'deny',reason?:string}` | 回答当前请求；过期 ID 拒绝。reason 仅用于 deny，trim 后 1–4000 个 UTF-16 单元。 |
| `mcp.setEnabled` | `{server:string,enabled:boolean}` | 当前会话启停，禁用会取消请求/关闭连接，不写配置。 |
| `mcp.discover` | `{server:string}` | 用户明确发现，后台获取工具名，不执行工具、不检查模型权限。 |
| `session.new` | `{}` | 空闲时新建会话，继承模型/思考选择。 |
| `session.list` | `{}` | 当前目录的会话列表，按已保存的最后消息/压缩记录时间倒序；跳过损坏快照，不按文件修改时间排序。 |
| `session.resume` | `{id:UUID}` | 空闲时恢复指定会话，失败保留当前会话。 |
| `model.cycle` | `{}` | 循环选择配置模型，下条 prompt 生效。 |
| `thinking.cycle` | `{}` | 循环选择当前模型支持的思考名称，下条 prompt 生效。 |

初始化/替换/取消等操作不能同时进行，冲突返回操作错误；生成或手动压缩期间可以查询状态和切换选择，工具等待时仍可答复权限。每条 prompt 固定模型连接和思考设置，包括其无限次工具续轮和自动压缩；手动压缩固定使用启动时的模型。新建/恢复前保存旧会话，失败不替换。

config/models 配置没有版本号，直接按当前字段结构读取，不迁移、不自动改写。凭据在请求时才解析，缺失密钥不阻塞初始化、恢复和切换。恢复或重载的模型/provider 不存在时使用可用默认模型；默认项也失效则选默认 provider 的首个模型，再选目录中其他可用模型。思考名称失效时尝试该模型配置默认值、全局默认、关闭思考对应名称，最后首个可用名称。详见[重载配置](reload.md)。

会话快照没有版本号，直接保存和读取当前 Rust 消息结构，不做格式转换。旧 TypeScript 消息结构不再支持；读取失败不改写文件。新会话没有用户消息时不写快照/latest。

生成期间分阶段保存：接受用户消息、收到完整模型回复（先保存工具调用计划，再等待权限）、工具开始执行、工具结果完成，以及压缩开始/完成。不等整轮工具续轮结束才保存；保存失败会停止本轮，阻止后续工具执行或模型请求。恢复时为未完成的工具补上中断结果，不自动重放。工具副作用与快照不是同一个事务：若执行后、结果保存前异常退出，仍可能无法判断副作用是否已发生。

## 状态

```typescript
interface AgentState {
  sessionId: string;
  cwd: string;
  revision: number;
  busy: boolean;
  items: ConversationItem[];
  modelName: string;
  thinkingLevel: string;
  contextWindow: number;
  contextTokens: number | null;
  error: string | null;
  permissionRequest: {
    id: string; tool: string; input: string; rules: string[];
    surface?: string | null;
    command?: string | null;
    fullCommand?: string | null;
    sessionScope: 'rules' | 'request';
  } | null;
  mcpServers: {
    name: string; enabled: boolean;
    status: 'disabled'|'not-connected'|'connecting'|'connected'|'failed';
    toolsKnown: boolean; tools: string[];
  }[];
}
interface ConversationItem {
  kind: 'user'|'assistant'|'thinking'|'toolCall'|'toolResult'|'notice';
  text: string;
  toolName?: string | null;
  command?: string | null;
  output?: string | null;
  status?: string | null;
  startedAt?: number | null;
  finishedAt?: number | null;
}
interface SessionSummary { id:string; title:string; updatedAt:number; }
```

revision 在进程内单调递增；客户端仍应以 `(sessionId,revision)` 判定变化。新会话不保证 revision 从 0 重置。后台流式通知合并至约 30Hz，不代表每个模型 token 都有独立 revision。

- contextTokens 是最近成功普通模型回复的 usage；初始为 0。成功压缩后为 null（未知），下一次普通 API 完整返回有效 usage 后恢复数值，工具续轮也可更新。未报告/失败/取消不会恢复压缩前的旧值；如果没有新成功压缩则仍保留最近统计。摘要或辅助标题的 usage 不更新此字段，压缩失败/取消不使统计失效。未知状态随会话恢复保留；不使用估算显示比例，内部压缩仍使用估算。
- 流式正文和思考更新当前消息，不重复追加完成回复。
- 工具调用和结果合并展示：command 是 bash 命令或文件路径、MCP `<action>::<target>`；text 不再包含完整 write/edit 参数。output 是限长结果，status 为 pending/running/success/error，时间为 Unix 毫秒。
- 思考使用 running/success 和开始/结束时间。压缩 notice 使用 compacting/compacted/compactionError，保留在历史位置，不作为普通 assistant 内容。
- 手动压缩不追加用户消息，不执行工具，也不继续生成普通回复。它忽略自动压缩开关和触发阈值，仍遵守近期消息保留设置、模型超时和取消；完成后保存摘要，失败不替换旧摘要或压缩边界。
- SessionSummary title 优先使用辅助模型生成的标题（最多 80 字符），否则来自首个用户消息（最多 200 字符）；updatedAt 为已保存消息和压缩记录中最后的活动时间（Unix 毫秒，包含回复完成、失败或取消），空会话不在列表中。读取、恢复、切换选择或重新保存相同内容不推进该时间；中断修复沿用已保存时间，不将读取时间当作新消息。

自动标题使用配置顶层 `auxiliaryModel`，后台生成不占用 busy、不追加 ConversationItem、不影响 contextTokens 或 updatedAt。`session.new`、`session.resume`、`agent.cancel` 不取消进行中的标题任务，关闭服务会取消全部标题请求；未完成的标题在恢复对应会话时重试。标题失败只写运行日志，不作为 AgentState.error。详情见[自动会话标题](session-titles.md)。

permissionRequest 非 null 时 busy 保持 true，工具尚未执行。各权限项依次确认；会话批准仅覆盖对应工具/权限项的规则，不覆盖 deny，`sessionScope: request` 仅复用相同请求。每项请求使用配置顶层 `permissionTimeoutMs` 独立计时，默认 3 分钟；未答复则自动拒绝并返回失败工具结果给模型继续处理，过期请求 ID 不再有效。input/command/理由可能敏感，不应记录或转发。见[权限控制](permissions.md)。

状态查询和打开 MCP 列表不连接服务器；发现状态会更新 revision。工具目录只返回名字，不返回服务器命令、环境或 schema。连接失败只报告 failed，不暴露原始传输诊断。

## 错误和通知

- HTTP 401：token 缺失或错误；HTTP 413：请求体超过上限。
- `-32700`：JSON 解析失败；`-32600`：请求包无效；`-32601`：未知方法。
- `-32602`：RPC 参数或协议版本校验失败；内部配置/快照问题不是参数错误。
- `-32000`：操作失败，例如未初始化、正在生成、配置损坏或读取会话失败。
- prompt 接受后发生的模型错误通过 AgentState.error 报告，最终 busy=false；工具失败保留在工具结果中，可由模型继续处理。

`agent.reload` 只接受省略参数或 `{}`。生成、压缩或权限等待期间拒绝重载，不自动取消它们。全部配置校验成功后才提交；失败不替换旧配置。重载提交由 core 持有，即使请求方断开也不会将 MCP 留在半替换状态，关闭服务会等待提交结束。进行中的标题任务继续用原配置，新请求使用新配置。

支持 JSON-RPC 批量请求（按顺序处理）；无 id 的合法通知没有 JSON 响应，HTTP 204。不会将后台状态刷新当作 prompt 确认。

不要自动重发网络失败的 prompt 或 MCP 调用：操作可能已被接受。先查询 agent.state 再决定后续处理。取消不回滚文件或远端副作用。
