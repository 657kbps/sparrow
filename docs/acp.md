# ACP v1 接入与 RPC 迁移

## 启动

```bash
sparrow --acp
```

编辑器或其他 ACP 客户端启动 Sparrow 子进程，通过 stdin/stdout 交换 UTF-8、换行分隔的 JSON-RPC 2.0 消息。stdout 只输出 ACP 消息；日志继续写入日志文件，登录提示使用 stderr。

这是 **ACP 协议版本 1**。Rust SDK 的包版本 `3.2` 不是协议版本。没有启用 SDK 的 v2 或不稳定协议功能。

旧 HTTP `/rpc`、`--rpc`、`--port`、Bearer Token 和 `ready` 输出已移除。`SPARROW_RPC_TOKEN`、`SPARROW_MANAGED` 不再用于外部协议。不要再通过 HTTP 轮询 `agent.state`。

## 内部架构

```text
                         ┌─ TUI：进程内 Operation + 合并后的状态快照
核心 Service / 存储 ─────┤
                         └─ ACP：Operation + 有序事件 → 官方 SDK → stdio
```

- `src/core/operation.rs` 定义类型化操作和输入检查，核心不再按 RPC 方法字符串分发。
- `src/core/events.rs` 定义模型内容增量、完整消息、权限请求和轮次完成事件。它不依赖 ACP 类型。
- `src/protocol/mod.rs` 保留 Sparrow 内部状态与 TUI 类型，不是 ACP wire schema。
- `src/acp/` 负责会话路由、协议语义、权限反向请求和消息转换。
- `src/runtime/worker.rs` 保留 TUI 的进程内通信，不经过 stdio 或 JSON 编解码。
- `src/core/test_support.rs` 仅在单元测试中编译，保留旧测试夹具的操作名称；它不是旧 RPC 服务或生产接口。

每个 ACP 活动会话有独立的 Service、工作目录、模型选择、MCP 管理器和权限状态。不同会话可并行运行；同一会话同时只接受一个轮次。客户端必须使用响应中的 `sessionId` 路由后续操作。

## 标准方法与能力

| 方法 | 行为 |
| --- | --- |
| `initialize` | 协商 ACP v1，返回 Sparrow 信息与能力，不创建会话 |
| `authenticate` | `methodId: "chatgpt"` 使用现有 ChatGPT 设备码登录；URL 和验证码显示在 stderr |
| `session/new` | 使用请求的绝对 `cwd` 创建、保存会话，并挂接客户端提供的 MCP 服务器 |
| `session/load` | 恢复已有会话，先通过 `session/update` 重放历史，再返回响应 |
| `session/resume` | 恢复已有会话，不重放历史 |
| `session/list` | 返回已保存的会话元数据；可按绝对 `cwd` 过滤，无分页 |
| `session/close` | 取消活动轮次，清理资源，但保留已保存历史 |
| `session/delete` | 删除已关闭的会话；活动会话需要先关闭 |
| `session/set_config_option` | 按模型 ID 或推理等级设置会话配置，返回完整 `configOptions` |
| `session/prompt` | 处理完整轮次，结束后返回 `stopReason` |
| `session/cancel` | 无响应的取消通知；原提问请求最终返回 `cancelled` |

支持文本提问、会话历史、工具状态、权限确认、提示模板命令、会话标题和上下文用量通知。模型或工具出错时通过原请求的 JSON-RPC error 返回，不冒充正常完成。

当前仅支持文本 ContentBlock。图片、音频、嵌入资源、额外工作目录、会话模式等能力不宣告支持。不使用客户端的文件系统或终端委托能力，工具仍由 Sparrow 本地执行。API Key 继续使用现有配置文件；`authenticate` 不用于修改 API Key。

MCP 支持客户端提供的 stdio 和 Streamable HTTP 连接，不支持旧 SSE。stdio 可执行文件路径必须为绝对路径。客户端配置仅作用于该会话，不写入 `mcp.json`，并在重新加载配置或切换 worktree 后保留。客户端配置覆盖同名全局与项目服务器。人类可读的服务器名称如果不能直接用作 Sparrow 的工具别名，会转换为稳定的 `acp_<hash>` 内部名称，原名保留在描述中。

在同一连接中再次加载活动会话时，工作目录和 MCP 配置必须匹配；需要更换配置时，先 `session/close`，再加载。恢复已创建的 worktree 会话应传入其当前工作目录，而不是最初的项目目录。

## 模型与推理等级

`session/new`、`session/load`、`session/resume` 的响应均包含标准 `configOptions`，Paseo 等客户端无需读取 Sparrow 的私有元数据：

- `id: "model"`、`category: "model"`：当前模型和模型列表。`value` 使用稳定的 `provider/model`，显示名称不作为标识。模型 ID 可以带命名空间（引用带 `/` 的模型时支持 `provider/<namespace/model>` 语法）；提供方名称中的 `%`、`/` 分别编码为 `%25`、`%2F`。客户端应原样传回 `value`。
- `id: "thought_level"`、`category: "thought_level"`：当前模型支持的推理等级，选项的标识（`value`）为标准规范等级（`off`、`minimal`、`low`、`medium`、`high`、`xhigh`、`max`），遵循模型的 `thinkingLevelMap`（键为规范等级，值为用户显示名称或 `null` 禁用）。不支持推理的模型只有 `off`。

模型列表与 TUI 循环切换共用候选规则：按 `enabledModels` 范围和顺序列出，未匹配任何范围时使用完整目录，过滤尚未配置凭据或登录的提供方；允许显式无密钥的本地提供方。当前模型即使在范围外或暂时缺少凭据，也保留在列表中，确保 `currentValue` 对应一个选项。可选择不表示远程服务保证账号有权访问该模型。

例如：

```json
{"jsonrpc":"2.0","id":5,"method":"session/set_config_option","params":{"sessionId":"<session-id>","configId":"model","value":"openai-codex/gpt-5.5"}}
{"jsonrpc":"2.0","id":6,"method":"session/set_config_option","params":{"sessionId":"<session-id>","configId":"thought_level","value":"high"}}
```

响应返回完整配置集，而不只是修改的选项。切换模型会采用该模型的默认/范围指定推理等级；再次选择当前模型不会重置已选等级。未知选项、未列出的模型、不支持的等级或错误的值类型返回 `-32602`，不改变会话配置。保存失败返回服务错误并恢复内存中的原配置。

选择只作用于当前会话，成功响应前已保存；即使尚未发送提问，关闭、重启后加载或恢复仍保留选择，不改写全局配置。轮次进行中也可设置，正在执行的轮次继续使用原模型，新选择从下一轮生效。

模型/等级切换、配置重载、登录完成和后台目录变化会通过 `session/update` 的 `config_option_update` 发送完整配置集，包括模型切换后变化的推理等级。没有实际变化时不重复通知；空闲会话也会收到更新。配置使用独立的变化订阅，不在每个文本片段上重新构建模型列表。

## 最小消息流程

客户端发送：

```json
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}}
{"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":"/absolute/project","mcpServers":[]}}
```

收到 `session/new` 的 `sessionId` 后发送：

```json
{"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":"<session-id>","prompt":[{"type":"text","text":"解释这个项目"}]}}
```

Sparrow 在轮次中发送 `session/update`，越界文件写入或显式 Shell 提权时向客户端调用 `session/request_permission`。读取不触发审批。客户端必须对权限请求的 ID 返回响应；可选项为 `allow_once`、`allow_session`、`deny`。`allow_once` 仅批准该次操作；`allow_session` 为当前会话开启 **Full Access**（包括该会话的子代理），不再保存规则级许可，也不修改配置。新建/恢复会话会重置为写沙箱。请求元数据仅包含工具、完整输入、可选的理由和子代理来源，不再包含命中的规则或命令片段。详见 [写沙箱与审批](sandbox.md)。

轮次结束时才响应请求 3：

```json
{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}
```

取消时发送通知，不给 `session/cancel` 添加请求 ID：

```json
{"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"<session-id>"}}
```

客户端同时应把待处理权限请求回应为 `{"outcome":{"outcome":"cancelled"}}`。取消确认是原 `session/prompt` 的 `stopReason: "cancelled"`，不是一个取消方法响应。

## Sparrow 扩展

初始化响应的 `agentCapabilities._meta["sparrow/session"]` 宣告扩展版本 1。使用标准允许的下划线前缀方法，不占用 ACP 标准命名空间：

```json
{"jsonrpc":"2.0","id":4,"method":"_sparrow/session","params":{"sessionId":"<session-id>","action":{"type":"reload"}}}
```

| `action.type` | 额外字段 | 响应 |
| --- | --- | --- |
| `state` | 无 | 当前 Sparrow 状态快照，含 `backgroundTasks`（包含运行中任务与已关闭的子代理快照）；轮次进行中也可读取 |
| `close_agent` | `id` | 关闭子代理，等待清理并释放 slot，在注册表中保留为 closed 快照；轮次进行中也可使用，类型安全 |
| `stop_background` | `id` | 终止后台 shell 任务的进程组并从任务列表中完全移除；轮次进行中也可使用，类型安全 |
| `steer` | `text` | 先取消旧轮次，再执行新轮次，完成后返回停止原因 |
| `compact` | 无 | 手动压缩；完成后返回停止原因 |
| `reload` | 无 | 重载配置后的状态 |
| `rewind` | `index` | 回退后的状态；index 只计用户消息 |
| `cycle_model` | 无 | 切换模型后的状态 |
| `cycle_thinking` | 无 | 切换推理等级后的状态 |
| `set_mcp_enabled` | `server`, `enabled` | 更新后的状态 |
| `discover_mcp` | `server` | 启动发现后的状态 |

除 `state`、`steer`、`close_agent`、`stop_background` 外，这些操作要求会话没有活动轮次。`steer` 在取消旧轮次之前检查输入。回退改变 Sparrow 的历史，不存在对应的标准 ACP 历史删除通知；实现回退扩展的客户端应根据响应中的状态重建本地历史显示。

`session_info_update._meta["sparrow/state"]` 附带模型名称、推理等级、工作目录、busy 和缓存命中率。权限请求的 `_meta["sparrow/request"]` 包含 Sparrow 的规则和权限范围说明。客户端拒绝权限时，可以在权限响应的 `_meta["sparrow/reason"]` 提供 1–4000 个 UTF-16 单元的理由；该扩展不是授权依据。

## 子代理与后台任务

`agent_collab` 为绑定任务的子代理提供持久化简报/看板、任务依赖、决策历史和定向消息。`state` 扩展的可选 `collaboration` 字段返回看板摘要；普通未启用协作的会话不增加该字段。`wait_agent.collaboration_since` 可选择在重要协作消息到达时提前返回，而不宣称执行完成。用户停止会同时撤销绑定任务（包括可能被消息唤醒的空闲执行者），冷恢复不自动重启。详细工具、权限和恢复协议见 [Subagent collaboration](subagent-collaboration.md)。

Sparrow 将长时间运行的工作严格划分为两个公开工具组，不存在通用任务工具或工具别名：
- **子代理工具组**：`spawn_agent`、`prompt_agent`、`wait_agent`、`view_agent`、`close_agent`。
- **后台命令工具组**：`bash`（带 `background: true`）、`wait_background`、`view_background`、`stop_background`。

两类任务的 ID **绝不互通**，传错工具类型将直接报错。两组工具统一在参数中使用 `id` / `ids` 字段名，ID 为标准 UUID 字符串（无前缀）。内部共享的任务注册表与状态中的 `backgroundTasks` 仅为保留 TUI 与状态快照的底层实现细节，不是外部统一的概念或接口。

模型可使用 `spawn_agent`、`prompt_agent` 管理独立子代理。子代理继承工作目录、指令、技能与权限，不继承主会话聊天记录；共享工作区文件，不能继续创建子代理或通过 `/worktree` 切换工作区。`spawn_agent` 立即返回子代理的 `id`。

`defaultSubagentModel` 与 `auxiliaryModel` 使用相同的语法和解析/归一化规则：`provider/model` 或 `provider/model/thinkingLevel`，当模型 ID 包含斜杠时使用 `provider/<namespace/model>[/thinkingLevel]` 语法；提供方名称包含斜杠时同样用尖括号包裹，例如 `<provider/name>/<namespace/model>/high`。这些配置引用不解码 `%` 转义序列，ACP 模型选项值的百分号编码规则保持不变。末尾填写的 `thinkingLevel` 为规范等级（如 `high`，内置规范等级包括 `off`、`minimal`、`low`、`medium`、`high`、`xhigh`、`max`），而非显示标签；`auxiliaryModel` 与配置的 `defaultModel` 同样支持此格式。不接受裸模型 ID。对默认/general 子代理，省略推理等级后缀时使用 `off`，独立于父会话的推理等级和模型默认值；整个设置未配置、为 `null`、空字符串或纯空白时，则继承当前主会话的模型/推理选择。启动或重载时，已失效的配置模型会被禁用并恢复继承，不支持的推理等级归一化为 `off`；语法格式错误会导致配置加载/重载报错。

后缀推理等级（以及省略后缀时的 `off` 默认值）仅适用于默认/general 子代理，即未指定 `agent_type`，或指定 `general` 且没有匹配的自定义 profile。自定义 profile 显式指定的 `model` 优先；未指定模型的 profile 使用 `defaultSubagentModel`，但保留自身的推理/继承规则，不使用该后缀：显式 `thinking` 使用规范推理等级且必须受目标模型支持，省略时继承父会话的等级（若支持），否则使用目标模型的默认值。名为 `general` 的自定义 profile 也遵循这些规则。Profile 的模型语法支持精确的 `provider/model-id`（带斜杠的模型 ID 使用 `provider/<namespace/model>`，带斜杠的提供方名称使用 `<provider/name>/model`）或唯一匹配的裸模型 ID；未知或有歧义的 profile 模型仍报错。

### 等待与即时查看

两类工具分别提供专用的等待和即时查看工具，互不混用：

- **子代理工具**：
  - `wait_agent`：被动等待子代理。接收 `ids`（最多 6 个 subagent ID，必填且非空）。默认 `until_done: true`，无截止时间等待本轮完整结束（包括工具、最终回复和收尾），中途文本/思考/进度不会结束等待。默认 `mode: "any"`（支持 `"any"` 与 `"all"`）。显式设置 `until_done: false` 才使用 `timeout_ms`（默认 10000，最长 24 小时），否则忽略该超时参数。响应包含 `agents` 数组和 `timed_out` 布尔值（仅 wait 工具返回 `timed_out`）；超时返回的运行中输出是草稿，不代表完成。等待超时不会取消子代理。等待已关闭的 agent 会立即返回终态 `closed`。
  - `view_agent`：**仅限即时读取**（不支持 `wait_ms`、`until_done`、`mode` 等等待参数）。传入 `{}`（或可选 `id` / `ids`，默认 `view: "summary"`）时以摘要方式列出当前会话注册表中的子代理（返回 `agents` 数组，包含运行中、已完成、失败、被中断及已关闭的子代理）。摘要列表单次最多返回 64 项，提供顶层 `offset`（基于 0 的条目索引）、`total_count`（完整条目总数）与 `next_offset`（下一页条目偏移，末尾为 null）；传入相同选择与 `offset=next_offset` 翻页。`limit` 仅控制内容页，不控制摘要返回数量。列表为实时快照，增删条目时偏移不保证稳定；已关闭 agent 仍保留且不占活跃 slot。查询单个 `id` 时，支持 `view: "reply" | "transcript"`，配合 `offset` 与 `limit`（Unicode 字符偏移与限制，默认/最大 4096 字符，遵循 `page.next_offset`）分页查阅 Markdown 回复或完整会话 transcript。
  - `close_agent` 工具：接收 `{"id": "…"}` 或 `{"ids": ["…", "…"]}`（1–64 个不重复 UUID，二选一），停止子代理并等待清理，释放 slot。所有 ID 预先验证；`id` 返回单个快照，`ids` 按输入顺序返回 `agents` 数组，逐项报告清理错误且继续处理其余 agent。TUI 中多个 ID 使用 `[id1, id2]` 显示。`sparrow/session` 的同名扩展操作仍接收单个 `id`。核心父会话在活跃注册表中保留轻量 `ClosedAgent` 快照（无后台 `Service`），状态标记为 `closed`（UI/列表中显示为 `Closed`）。已关闭子代理不占 slot，其 transcript 为只读，可通过 `view_agent` 查阅；父会话恢复后也可通过 `view_agent` 读取归档。`prompt_agent` 无法重启已关闭的子代理。
- **后台命令工具**：
  - `wait_background`：被动等待后台 shell 命令。接收 `id` 或 `ids`（最多 64 个，二者不可同时传入）。默认 `timeout_ms: 10000`，默认 `mode: "any"`（支持 `"any"` 与 `"all"`）。`until_done: true` 表示无截止时间等待。响应包含 `backgrounds` 数组和 `timed_out` 布尔值。等待超时不会取消后台命令。
  - `view_background`：**仅限即时读取**（不支持 `wait_ms`、`until_done`、`mode` 等等待参数）。传入 `{}`（或可选 `id` / `ids`，默认 `view: "summary"`）时以摘要方式列出当前会话注册表中的后台命令（返回 `backgrounds` 数组；单次最多返回 64 项，提供顶层条目 `offset`、`total_count` 与 `next_offset`，同样带 `offset=next_offset` 翻页，`limit` 不控制摘要条目数；列表为实时状态，增删命令时偏移不稳定）。查询单个 `id` 时，`view: "output"` 配合 `offset` 与 `limit`（Unicode 字符偏移与限制，遵循 `page.next_offset`）分页读取保留的 bash 输出（通常最多 500 行/16 KiB）。若输出被截断，`full_output_path` 指向私有完整日志文件。
  - `stop_background`：`{"id": "…"}` 终止后台 shell 命令的进程组并等待清理，并从任务列表中完全移除。

需要结果时优先使用 `wait_agent` 或 `wait_background` 单次等待，避免反复短轮询。取消等待不会取消底层任务。等待期间每秒刷新状态 revision（不是向模型流式发送中间 tool result），`backgroundTasks[].progress` 可供客户端展示阶段与计数。普通未绑定任务的 agent 在完成/失败/被中断后可用 `prompt_agent` 在同一历史中开始下一轮；`interrupt: true` 等待当前轮取消后追加纠正，不回滚文件。绑定协作任务的执行者遵循任务状态：提交后只允许显式只读澄清，已撤销的 attempt 必须关闭、重开任务并重新启动。详见 [后台任务语义](background-tasks.md)。

主轮次结束不会停止后台任务；`session/cancel` 中止轮次时会中断该会话中所有正在运行的**子代理**（不限定为该轮创建），普通未绑定任务的空闲会话保留供后续输入；绑定任务的 attempt 即使空闲也会被撤销并清理其后台命令，避免被协作消息复活。父会话后台 shell 命令仍继续运行。`state` 扩展的 `backgroundTasks` 包含任务 ID、种类、状态、描述与输出，用于 TUI 和客户端状态显示。客户端可在轮次进行中通过类型安全的扩展操作清理任务：`close_agent`（关闭子代理，释放 slot，保留 `ClosedAgent` 快照）或 `stop_background`（终止 shell 进程组并从列表中移除）；也可以通过 `session/close` 清理全部任务。父会话替换、重载、回退、切换工作区和进程退出会清空活跃会话注册表（包括保留的快照）并停止全部运行中的后台任务；旧 ID 不能在重启后恢复运行，但恢复父会话后仍可通过 `view_agent` 从 session store 归档中读取子代理历史与导出产物。

子代理的权限反向请求使用会话生命周期订阅，**主轮次结束后仍可能收到 `session/request_permission`**。`_meta["sparrow/request"].agentId` 标明来源，工具请求 ID 带子代理命名空间，避免与主轮次冲突。子代理的权限请求被取消时只拒绝该请求，不取消主轮次。子代理内容不混入主会话的文本流；结果通过管理工具或状态快照显式读取。

## 事件与退出

- TUI 使用的 `watch` 状态变化可以合并。ACP 使用独立的有序事件队列，不把 `watch` 当作完整事件流。
- 模型文本通过增量事件发送，不为每个片段复制完整会话。队列有容量上限；接收端落后导致溢出时，当前轮次报错并取消，不静默跳过通知。
- 消息保存稳定 ID；较旧的快照没有该字段时仍可读取。工具 wire ID 使用消息身份和模型调用 ID，避免模型重复使用调用 ID 或回退后重用消息位置时发生冲突。
- ACP v1 的文本片段不能撤回。网络重试或模型最终内容校正需要替换已输出内容时，使用新的消息/修订 ID；已经显示的失败尝试不会被假装删除。保存历史仍以核心最终确认的内容为准。
- 工具意图经 Rig 验证并持久化后才发布，工具结果在持久化后发布。完成事件之前的通知先进入协议输出队列，再响应提问。
- stdin EOF、SIGINT、SIGTERM 会取消所有会话，停止连接与子进程。退出依赖最近一次已保存检查点，不等待无限期的磁盘 I/O；清理超时后终止剩余进程组。

## 验证

`tests/acp.rs` 覆盖官方 Rust SDK 客户端互通（含配置选项）、权限反向请求、轮次完成时机、取消、并行会话、steer、断连与历史重放。`tests/acp_config.rs` 模拟客户端从标准字段读取模型列表，覆盖严格选择、会话隔离、重启恢复、重载/循环通知、轮次中切换以及空闲时后台目录更新。`tests/cli.rs` 覆盖协商、命令行、指定工作目录、会话目录与删除、MCP stdio 输出隔离。`tests/persistence.rs` 保留强制退出后不重复执行已完成工具的回归检查。

参考：

- [ACP v1 概览](https://agentclientprotocol.com/protocol/overview)
- [传输](https://agentclientprotocol.com/protocol/transports)
- [会话设置](https://agentclientprotocol.com/protocol/session-setup)
- [会话配置选项](https://agentclientprotocol.com/protocol/session-config-options)
- [提问轮次](https://agentclientprotocol.com/protocol/prompt-turn)
- [工具与权限](https://agentclientprotocol.com/protocol/tool-calls)
- [官方 Rust SDK](https://github.com/agentclientprotocol/rust-sdk)
