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
- `src/core/events.rs` 定义模型内容增量、完整消息、工具调用和轮次完成事件。它不依赖 ACP 类型。
- `src/protocol/mod.rs` 保留 Sparrow 内部状态与 TUI 类型，不是 ACP wire schema。
- `src/acp/` 负责会话路由、协议语义和消息转换。
- `src/runtime/worker.rs` 保留 TUI 的进程内通信，不经过 stdio 或 JSON 编解码。
- `src/core/test_support.rs` 仅在单元测试中编译，保留旧测试夹具的操作名称；它不是旧 RPC 服务或生产接口。

每个 ACP 活动会话有独立的 Service、工作目录、模型选择和 MCP 管理器。不同会话可并行运行；同一会话同时只接受一个轮次。客户端必须使用响应中的 `sessionId` 路由后续操作。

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

Sparrow 在轮次中通过 `session/update` 发送流式内容、工具调用和状态更新。文件操作与 Shell 命令使用 Sparrow 进程的系统权限执行。

轮次结束时才响应请求 3：

```json
{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}
```

取消时发送通知，不给 `session/cancel` 添加请求 ID：

```json
{"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"<session-id>"}}
```

取消确认是原 `session/prompt` 的 `stopReason: "cancelled"`，不是一个取消方法响应。

## Sparrow 扩展

初始化响应的 `agentCapabilities._meta["sparrow/session"]` 宣告扩展版本 1。使用标准允许的下划线前缀方法，不占用 ACP 标准命名空间：

```json
{"jsonrpc":"2.0","id":4,"method":"_sparrow/session","params":{"sessionId":"<session-id>","action":{"type":"reload"}}}
```

| `action.type` | 额外字段 | 响应 |
| --- | --- | --- |
| `state` | 无 | 当前 Sparrow 状态快照，含后台 shell 命令列表 `backgroundTasks`；轮次进行中也可读取 |
| `stop_background` | `id` | 终止后台 shell 任务的进程组并从任务列表中完全移除；轮次进行中也可使用，类型安全 |
| `steer` | `text` | 先取消旧轮次，再执行新轮次，完成后返回停止原因 |
| `compact` | 无 | 手动压缩；完成后返回停止原因 |
| `reload` | 无 | 重载配置后的状态 |
| `rewind` | `index` | 回退后的状态；index 只计用户消息 |
| `cycle_model` | 无 | 切换模型后的状态 |
| `cycle_thinking` | 无 | 切换推理等级后的状态 |
| `set_mcp_enabled` | `server`, `enabled` | 更新后的状态 |
| `discover_mcp` | `server` | 启动发现后的状态 |

除 `state`、`steer`、`stop_background` 外，这些操作要求会话没有活动轮次。`steer` 在取消旧轮次之前检查输入。回退改变 Sparrow 的历史，不存在对应的标准 ACP 历史删除通知；实现回退扩展的客户端应根据响应中的状态重建本地历史显示。

`session_info_update._meta["sparrow/state"]` 附带模型名称、推理等级、工作目录、busy 和缓存命中率。

## 后台 shell 命令

模型通过 `bash`（Unix）或 `pwsh`（Windows）的 `background: true` 启动后台命令，立即获取标准 UUID 格式的 `id`。状态扩展的 `backgroundTasks` 提供命令 ID、种类、状态、描述与输出，供客户端展示。每会话最多同时运行 64 个后台命令。

- `wait_background` 接收 `id` 或 `ids`（最多 64 个，不可同时指定），默认 `timeout_ms: 10000`、`mode: "any"`，支持 `mode: "all"`。`until_done: true` 无截止时间等待。响应包含 `backgrounds` 和 `timed_out`。超时或取消等待不会停止命令；等待期间每秒刷新状态 revision。
- `view_background` 即时读取状态，不接受等待参数。默认摘要列表返回 `backgrounds`，每页最多 64 项，使用顶层 `offset`、`total_count`、`next_offset` 翻页。`limit` 只控制输出页。对单个 `id` 使用 `view: "output"`，通过 Unicode 字符 `offset`、`limit` 和 `page.next_offset` 分页读取保留输出（通常最多 500 行/16 KiB）。截断时 `full_output_path` 指向私有完整日志，可用 `read` 读取。
- `stop_background` 接收单个 `id`，停止命令进程组、等待清理并从列表移除。客户端可在轮次进行中调用 `_sparrow/session` 的同名操作；未知 ID 返回错误。

前台轮次完成、`steer` 和 `session/cancel` 均保留后台 shell 命令。需要结果时使用 `wait_background`，避免反复短轮询。`session/close`、会话替换、重载、回退、切换工作区与进程退出会停止运行中的后台命令并清空活跃注册表。旧 ID 仅属于该活跃会话，恢复后不能重新连接或自动启动命令。详见 [后台任务语义](background-tasks.md)。

## 事件与退出

- TUI 使用的 `watch` 状态变化可以合并。ACP 使用独立的有序事件队列，不把 `watch` 当作完整事件流。
- 模型文本通过增量事件发送，不为每个片段复制完整会话。队列有容量上限；接收端落后导致溢出时，当前轮次报错并取消，不静默跳过通知。
- 消息保存稳定 ID；较旧的快照没有该字段时仍可读取。工具 wire ID 使用消息身份和模型调用 ID，避免模型重复使用调用 ID 或回退后重用消息位置时发生冲突。
- ACP v1 的文本片段不能撤回。网络重试或模型最终内容校正需要替换已输出内容时，使用新的消息/修订 ID；已经显示的失败尝试不会被假装删除。保存历史仍以核心最终确认的内容为准。
- 工具意图经 Rig 验证并持久化后才发布，工具结果在持久化后发布。完成事件之前的通知先进入协议输出队列，再响应提问。
- stdin EOF、SIGINT、SIGTERM 会取消所有会话，停止连接与子进程。退出依赖最近一次已保存检查点，不等待无限期的磁盘 I/O；清理超时后终止剩余进程组。

## 验证

`tests/acp.rs` 覆盖官方 Rust SDK 客户端互通（含配置选项）、工具调用更新、轮次完成时机、取消、并行会话、steer、断连与历史重放。`tests/acp_config.rs` 模拟客户端从标准字段读取模型列表，覆盖严格选择、会话隔离、重启恢复、重载/循环通知、轮次中切换以及空闲时后台目录更新。`tests/cli.rs` 覆盖协商、命令行、指定工作目录、会话目录与删除、MCP stdio 输出隔离。`tests/persistence.rs` 保留强制退出后不重复执行已完成工具的回归检查。

参考：

- [ACP v1 概览](https://agentclientprotocol.com/protocol/overview)
- [传输](https://agentclientprotocol.com/protocol/transports)
- [会话设置](https://agentclientprotocol.com/protocol/session-setup)
- [会话配置选项](https://agentclientprotocol.com/protocol/session-config-options)
- [提问轮次](https://agentclientprotocol.com/protocol/prompt-turn)
- [工具调用](https://agentclientprotocol.com/protocol/tool-calls)
- [官方 Rust SDK](https://github.com/agentclientprotocol/rust-sdk)
