# RPC v5

传输：`POST http://127.0.0.1:<port>/rpc`，JSON-RPC 2.0，`Content-Type: application/json`，`Authorization: Bearer <token>`。core CLI 默认 port 为 `0`，让 OS 分配可用端口。

**core 是配置、模型、会话和工作目录的唯一所有者。** TUI 只发送用户操作，不读取模型配置、解析密钥或提供会话存储路径。v4 增加权限请求与确认操作，v5 从状态快照中移除 `ui.thinkingMaxLines` 和 `ui.toolMaxLines`，两者都与旧客户端不兼容；config/models 及会话文件仍是版本 1。请同时更新 core 和 TUI。

TUI 启动 `node --import <repo>/node_modules/tsx/dist/loader.mjs <repo>/core/main.ts --port 0`，设置 `SPARROW_RPC_TOKEN` 和 `SPARROW_MANAGED=1`，保持 stdin 管道打开。core 继承启动时的工作目录；配置从该进程的用户 home 下读取，不从工作项目中读取。

core stdout 第一行是唯一的握手消息，常规日志写入文件：

```json
{"type":"ready","protocolVersion":5,"port":12345,"token":"<local secret>","logFile":"/home/user/.local/state/sparrow/logs/core-<runId>-<pid>.jsonl"}
```

token 只用于本地进程认证，不要转发端口、公开握手或将 token 写入日志。独立运行 `pnpm run core` 也会生成 token；可以指定 `SPARROW_RPC_TOKEN`，但不应把 token 写入版本控制。握手中的 `logFile` 用于故障定位，不是配置文件位置。

## 方法

除 `session.list` 返回 `SessionSummary[]` 外，成功的方法返回 `AgentState`。

| 方法 | params | 行为 |
| --- | --- | --- |
| `agent.initialize` | `{protocolVersion:5, resume?:boolean}` | 初始化一次。core 读取并迁移配置、解析模型和凭据、规范化工作目录并创建/恢复会话。resume 默认为 false。 |
| `agent.state` | `{}` | 获取完整展示状态，不含配置密钥或 provider 内部消息。 |
| `agent.prompt` | `{text:string}` | 提交非空文本，立即返回 busy 状态；生成在后台继续。 |
| `agent.cancel` | `{}` | 取消模型/工具及等待中的权限确认，并等本轮保存结束，返回最终状态。 |
| `permission.respond` | `{id:UUID, decision:'allow_once'|'allow_session'|'deny', reason?:string}` | 回答当前权限请求，立即返回状态；失效请求 ID 会被拒绝。reason 仅用于 deny，trim 后须为 1–4000 个 UTF-16 单元，并作为工具失败结果返回模型。 |
| `mcp.setEnabled` | `{server:string, enabled:boolean}` | 修改当前会话的 MCP 启用状态；禁用会关闭连接和取消未完成请求，不写入配置。 |
| `mcp.discover` | `{server:string}` | 明确的用户发现操作，在后台连接并获取工具名；立即返回状态，不执行工具，也不触发模型权限确认。 |
| `session.new` | `{}` | 空闲时创建新会话，继承当前模型/thinking 选择，不删除旧文件。 |
| `session.list` | `{}` | 当前目录的历史会话，按更新时间倒序；损坏快照跳过并记日志，不改写文件或 latest 指针。 |
| `session.resume` | `{id:UUID}` | 空闲时恢复指定快照及其模型/thinking 选择，失败保留当前会话。 |
| `model.cycle` | `{}` | 循环选择下一个配置模型，立即更新展示，只在下一条 prompt 生效。 |
| `thinking.cycle` | `{}` | 循环选择当前模型支持的 thinking 名称，生效时机与模型选择相同。 |

所有方法参数都采用严格校验，未知字段会被拒绝；无参数的方法也可省略 params，但显式提供时必须是空对象。初始化传入旧版 `config`、`models`、`cwd` 或 `sessionDir` 会被拒绝。TUI 默认发送 `resume:false`；仅 `--resume` 发送 true。配置读取期间也属于初始化中，拒绝重复初始化、prompt 和新会话；关闭会等待正在加载配置/创建会话的操作并完成取消。

恢复会话优先使用会话记录中的 provider、model、thinking 名称，但端点和密钥始终来自 core 当前读取的 models 配置。已删除或改名的选择静默回退，不阻塞恢复：provider 或 model 不存在时改用当前配置的默认模型；仅 thinking 名称不存在时保留原模型，优先改用该模型的 `modelThinkingLevels`，未配置或不可用时用当前支持的第一个 thinking 名称（无可用名称则退回当前配置）。回退结果会写回会话快照，避免下次恢复重复回退，并在日志中记录。凭据同样只在请求时解析：`provider.apiKey` 可省略，表示该 provider 无需密钥；缺失的环境变量、无效引用和空值都不阻塞初始化、恢复或切换，只在真正发起请求时通过 `AgentState.error` 报出。应用和模型配置不做热更新，`/new` 不重新读取这两个文件；MCP 配置在创建会话时重新读取，启用状态的会话覆盖不会继承。

## 状态

```typescript
interface AgentState {
  sessionId: string;
  cwd: string; // core 规范化后的工作目录；TUI 可将 home 前缀缩写为 ~
  revision: number; // 当前 session 内单调递增，新会话从 0 开始
  busy: boolean;
  items: {kind: 'user' | 'assistant' | 'thinking' | 'toolCall' | 'toolResult' | 'notice'; text: string}[];
  modelName: string;
  thinkingLevel: string; // 展示名称，thinking 映射由 core 处理
  contextWindow: number;
  contextTokens: number; // 最近一次完成的模型回复所报告的用量，不是累计计费量；首次统计前为 0
  error: string | null;
  permissionRequest: {
    id: string; tool: string; input: string; rules: string[];
    surface?: string; // 当前待确认的权限项，例如 external_directory_read 或 bash
    command?: string; fullCommand?: string; // Bash：触发确认的命令与完整工具命令
    sessionScope?: 'rules' | 'request'; // 默认 rules；分析不确定时仅批准相同请求
  } | null;
  mcpServers: {
    name: string;
    enabled: boolean;
    status: 'disabled' | 'not-connected' | 'connecting' | 'connected' | 'failed';
    toolsKnown: boolean;
    tools: string[]; // 只含工具名，不返回完整 schema、服务器命令、环境变量或凭据
  }[];
}
```

`permissionRequest` 非 null 时，工具尚未执行，`busy` 保持 true。客户端显示请求并用其 ID 回答；一次操作涉及不同权限项时分别确认，批准后可能出现新 ID 的下一项请求，全部批准后才执行工具，拒绝任意一项就停止。允许一次或会话批准只覆盖当前请求列出的规则，不写入配置，也不能覆盖 deny。规则批准按工具、工作目录和权限项隔离，其他参数命中同一规则时可复用；未批准的规则仍须确认。若 `sessionScope` 为 `request`，分析不确定，该请求的会话批准仅覆盖相同请求。拒绝可附理由，模型收到包含该理由的失败工具结果。无人回答时保持等待；`agent.cancel` 和进程关闭会解除等待。input、command、fullCommand 和拒绝理由可能含敏感信息，不应记录或转发。详见 [权限控制](permissions.md)。

`mcpServers` 和两个 MCP 管理方法是在 v4 上增加的可选能力，不改变既有方法；旧客户端可忽略新增字段。状态查询和打开列表页不会连接服务器；`mcp.discover` 在后台获取元数据，连接及空闲断开会递增 revision，TUI 通过原有轮询刷新。发现操作不改变对话、模型用量或生成 busy 状态，也不写入会话。失败只报告 `failed`，不将可能含凭据的传输错误发给客户端。用户明确请求发现时不应用模型工具调用权限，但模型的 `mcp` 工具仍正常检查 permission。MCP 配置及列表页操作见 [MCP](mcp.md)。

上下文百分比只使用模型 API 返回的完整用量统计，不做本地估算，也不显示 `~`。发送新消息、流式回复、工具结果和上下文压缩期间保留上次统计值；错误、取消或未报告用量的回复不覆盖它。恢复会话时使用历史中最近一次有效统计，新会话从 0 开始。自动压缩和请求前容量检查仍使用内部估算。

TUI 只根据这个快照渲染对话、目录和状态栏，不再维护应用/模型配置类型及默认值。v5 移除了 v4 时期为兼容保留的 `ui.thinkingMaxLines` 和 `ui.toolMaxLines`：展开内容不按固定行数截断，配置里遗留的 `ui` 字段会被忽略且不再校验。输入编辑、键盘映射、终端尺寸、折行、滚动和光标定位仍属于 UI 交互。

stream 中的正文/思考/工具参数显示为当前 partial；完成后由完整消息替换，不追加重复文本。UI 展开或收起不改变 LLM 上下文或存储消息。`maxTokens` 即使等于 `contextWindow` 也能接受正常 prompt，pi-ai 会按剩余空间调整实际输出上限。

工具调用与对应结果在展示层合并为一个 `toolCall`，不改变存储/provider 消息。工具项增加可选 `toolName`、`command`、`output`、`status: pending|running|success|error`、`startedAt`、`finishedAt`（Unix 毫秒）。`command` 是展示摘要：bash 保留命令，read/write/edit 仅显示 `path`，MCP 显示 `<action>::<target>`（search、describe、tool、connect、list、status），其他工具保留原参数展示。完整调用参数仍保存在 provider/会话消息中，不改变执行输入；工具名称大小写、状态符号及名称与命令之间的空格由 UI 决定。孤立结果仍可显示为 `toolResult`；思考和正文分别是 thinking/assistant。thinking 项复用 `status: running|success` 和时间字段表示思考块生命周期，文本生成尚未结束时也可结束思考计时；旧会话缺失计时元数据时显示 `0.0s`。每次压缩在发生位置插入 `notice` 项，带 `status: compacting`、`startedAt` 和文本 `Compacting context`；成功后原地更新为 `status: compacted`、文本 `Context compacted` 并补充 `finishedAt`。失败、取消或中断使用 `status: compactionError` 和相应文本。这些项随会话保存，结束后不移除，也不参与模型输入。TUI 居中展示状态文本，两侧以横线填满正文宽度，压缩中显示 80ms spinner，成功显示 `⌘`，整体使用独立的 `compaction` 配方（默认前景为 ANSI 7，与工具名称相同）及普通消息间距。不把摘要作为普通 assistant 回复展示。

```typescript
interface SessionSummary {
  id: string;
  title: string; // 第一条用户消息，旧版空快照为 New session
  updatedAt: number; // 文件修改时间，Unix 毫秒
}
```

创建或恢复会话前先保存旧会话的当前选择；保存失败则不替换当前会话。选择变化允许发生在生成期间，但 core 为每条 prompt 固定模型连接，包括该条消息的所有工具续轮及压缩请求。新选择不取消或重新发送当前请求。选择在有用户消息的会话后续保存/退出时写入，不改写配置默认值。新会话首次发送前不写快照或 latest 指针，列表不包含尚未保存的新会话。没有 reasoning 的模型只循环到解析为 off 的名称；自定义 mapping 只使用配置名称。

TUI 按 `(sessionId, revision)` 判定轮询变化。用户操作响应始终单独确认，不把后台状态轮询误当作 prompt 确认，也不因恢复会话 revision 相同而漏掉更新。轮询恢复只清除连接故障状态，不删除已显示的错误消息或发送失败的草稿；会话替换等待确认期间暂停正文编辑，失败后恢复原草稿。界面关闭会取消正在等待的 HTTP 请求，再关闭 core，不必等待 15 秒的 HTTP 超时。

## 错误

- HTTP 401：bearer token 缺失或错误。
- HTTP 413：请求体超过上限。
- JSON-RPC 标准错误：解析错误、无效请求、未知方法等。
- `-32602`：仅指 RPC 参数校验失败或协议版本不支持；core 内部的配置/快照校验失败属于 `-32000`。
- `-32000`：当前操作失败，例如未初始化、正在生成、配置文件损坏、模型不存在或会话读取失败。
- prompt 被接受后的模型/工具循环错误通过 `AgentState.error` 报告；`busy` 最终变为 false。

TUI 将生成错误、RPC/连接错误以及本地操作错误作为独立的红色消息显示在消息区域，不占用状态栏。错误消息支持换行、折行和滚动，保留到新建或切换会话；发生错误时返回对话页并滚动到末尾，输入草稿不变。重复状态快照不会重复追加同一次生成错误；持续连接故障的相同错误也只显示一次，恢复后再次发生则追加新消息。工具执行错误仍显示在对应的失败工具块中。

这些独立错误消息仅由 TUI 在渲染时合并，不修改 core 的 `AgentState.items`、会话存储或模型消息，也不会随下一条 prompt 发送给模型。它们不计入上下文占用，重启 TUI 后不保留。

不要在网络失败时自动重发 prompt：请求可能已被 core 接受。先获取 `agent.state` 确认，再决定是否重试。取消不会回滚文件变化。

首版的完整快照和轮询适合短会话；后续增量事件应保留本状态入口，以便重连恢复。两端日志格式与路径见 [日志](logging.md)。
